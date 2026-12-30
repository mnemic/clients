<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Tests\Unit;

use Mnemic\CancelHandle;
use Mnemic\Connection;
use Mnemic\ConnectionOptions;
use Mnemic\ConnectionUrl;
use Mnemic\Exception\MnemicException;
use Mnemic\Exception\RequestTimeoutException;
use Mnemic\Exception\ServerException;
use Mnemic\Exception\SessionEndedException;
use Mnemic\Exception\SessionTerminatedException;
use Mnemic\Exception\TransientException;
use Mnemic\Exception\UserException;
use Mnemic\Exception\ValueException;
use Mnemic\Pool;
use Mnemic\PoolOptions;
use Mnemic\Protocol\Feature;
use Mnemic\RetryPolicy;
use Mnemic\SessionParameter;
use Mnemic\StatementAnswer;
use Mnemic\Telemetry\ErrorType;
use Mnemic\Tests\Support\EngineTestCase;
use Mnemic\Transaction;
use Mnemic\TransactionOptions;
use PHPUnit\Framework\Attributes\DataProvider;

/**
 * What a connection asks its server for and gives it, session parameters from the URL and the options and the features
 * whose answers it reads, and what it makes of those answers.
 */
final class SessionFeaturesTest extends EngineTestCase
{
    public function testNoDumpShowsTheValueOfASessionParameter(): void
    {
        $options = $this->options(sessionParameters: [new SessionParameter('kit.p', 'v4lue')]);
        ob_start();
        var_dump($options->sessionParameters, ConnectionUrl::parse('tcp://app@h/shop?set.kit.q=v4lue'));
        $dumped = (string) ob_get_clean() . print_r($options->sessionParameters, true);
        self::assertStringContainsString('kit.p', $dumped);
        self::assertStringContainsString('kit.q', $dumped);
        self::assertStringNotContainsString('v4lue', $dumped);
    }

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
        $this->engine->predatesParameters = $this->engine->predatesFeatures = true;
        $connection = $this->connect($this->options(sessionParameters: [new SessionParameter('kit.p', 'x', true)]));
        self::assertSame([1, 0, 0], array_map(static fn(array $asked): int => \count($asked['parameters']), $this->engine->asked));
        self::assertSame(1, $connection->execute('INSERT')->affectedCount);
        $connection->close();

        // Caught rather than expected: PHPUnit 13 deprecates expectExceptionMessage(), whose replacement PHPUnit 12 lacks.
        try {
            $this->connect($this->options(sessionParameters: [new SessionParameter('kit.p', 'x')]));
            self::fail('The session started.');
        } catch (UserException $refused) {
            self::assertStringContainsString('Refused.', $refused->getMessage());
        }
    }

    public function testAConnectionAsksForEveryFeatureTheClientReadsAndForNoneWhereAnOldServerRefusesThem(): void
    {
        $this->connect()->close();
        $this->engine->predatesFeatures = true;
        $connection = $this->connect();
        $asked = Feature::READ | Feature::ServedHere->value;
        self::assertSame([$asked, $asked, 0], array_column($this->engine->asked, 'features'));
        self::assertSame(1, $connection->execute('INSERT')->affectedCount);
        $connection->close();
    }

    /**
     * @return array<string, array{string, class-string<ServerException>, string}>
     */
    public static function stops(): array
    {
        return [
            'a drain' => ['STATEMENT_DRAINED', TransientException::class, 'Transient/STATEMENT_DRAINED'],
            'a catalog publication' => ['CATALOG_PUBLICATION_RETRY', TransientException::class, 'Transient/CATALOG_PUBLICATION_RETRY'],
            'the end a plugin asked for' => ['END', SessionEndedException::class, 'Transient/SESSION_ENDED'],
            'the end of the session' => ['TERMINATE', SessionTerminatedException::class, 'Cancellation/SESSION_TERMINATED'],
        ];
    }

    /**
     * @param class-string<ServerException> $server
     */
    #[DataProvider('stops')]
    public function testWhatStopsACancelledStatementIsItsCancellationAndRunsNothingAgain(string $stops, string $server, string $type): void
    {
        $this->engine->stops = $stops;
        $pool = $this->pool();
        $runs = 0;
        try {
            $pool->runTransaction(static function (Transaction $transaction) use (&$runs): void {
                $runs++;
                $transaction->execute('HANG', timeout: 0.05);
            });
            self::fail('The statement was not cancelled.');
        } catch (RequestTimeoutException $error) {
            self::assertInstanceOf($server, $error->server);
            self::assertSame($type, ErrorType::of($error)[0]);
        }
        self::assertSame(1, $runs);
        $pool->close();
    }

    public function testTheEndAPluginAskedForNamesItsReasonForTheStatementItMetAndEveryLaterOne(): void
    {
        $connection = $this->connect();
        foreach (['END', 'INSERT'] as $statement) {
            try {
                $connection->execute($statement);
                self::fail('The session went on.');
            } catch (SessionEndedException $error) {
                self::assertSame(['MAINTENANCE', 'SESSION_ENDED', null], [$error->reason, $error->errorCode, $error->sessionState]);
            }
        }
        self::assertTrue($connection->isClosed());
    }

    /**
     * @return array<string, array{string, int}>
     */
    public static function met(): array
    {
        return ['a statement' => ['INSERT', 2], 'its COMMIT' => ['COMMIT', 2], 'its BEGIN' => ['BEGIN', 1]];
    }

    #[DataProvider('met')]
    public function testATransactionTheEndMetRunsAgainOnANewConnection(string $command, int $expected): void
    {
        $this->engine->endsAt = $command;
        $pool = $this->pool();
        $runs = 0;
        $pool->runTransaction(static function (Transaction $transaction) use (&$runs): void {
            $runs++;
            $transaction->execute('INSERT');
        }, new TransactionOptions(retry: new RetryPolicy(initialDelay: 0.001)));
        self::assertSame($expected, $runs);
        self::assertCount(2, $this->engine->connections);
        self::assertSame(['BEGIN', 'INSERT', 'COMMIT'], \array_slice($this->engine->commands(), -3));
        $pool->close();
    }

    /**
     * A handler that writes down each answer it is told of and then fails.
     *
     * @param list<string> $seen
     *
     * @return \Closure(StatementAnswer): void
     */
    private static function recording(array &$seen): \Closure
    {
        return static function (StatementAnswer $answer) use (&$seen): never {
            $values = array_map(static fn(string $name, string|int|bool $value): string => ' ' . $name . '=' . $value, array_keys($answer->annotations), $answer->annotations);
            $seen[] = $answer->mql . ($answer->succeeded ? ' true' : ' false') . implode('', $values);
            throw new \RuntimeException('The handler failed.');
        };
    }

    public function testStatementAnswersReachTheApplicationWithTheirValuesBeforeTheCallerSeesThemEnd(): void
    {
        $seen = [];
        $last = static function () use (&$seen): ?string {
            return $seen[\count($seen) - 1] ?? null;
        };
        $connection = $this->connect($this->options(onStatementAnswered: self::recording($seen)));
        foreach ($connection->query('NOTEROWS') as $row) {
            self::assertCount(1, $row->toArray());
        }
        self::assertSame('NOTEROWS true kit.note=NOTEROWS', $last());
        $connection->execute('INSERT 1');
        self::assertSame('INSERT 1 true', $last());
        $connection->execute('NOTE 2');
        self::assertSame('NOTE 2 true kit.note=NOTE 2', $last());
        try {
            $connection->execute('NOTEFAIL');
            self::fail('The statement succeeded.');
        } catch (UserException) {
            self::assertSame('NOTEFAIL false kit.note=NOTEFAIL', $last());
        }
        $connection->close();
    }

    public function testStatementAnswersAreToldOnceForEveryStatementAndNeverForAResetOneNeverSentOrOneNeverAnswered(): void
    {
        $seen = [];
        $connection = $this->connect($this->options(onStatementAnswered: self::recording($seen)));
        $connection->runTransaction(static fn(Transaction $transaction): object => $transaction->execute('INSERT'));
        $connection->subscribe('SUBSCRIBE TO [A].[B]')->close();
        $connection->reset();
        $handle = new CancelHandle();
        $handle->cancel();
        foreach ([static fn(): array => $connection->batch(['UPDATE', 'FAIL']), static fn(): object => $connection->execute('NEVER', cancel: $handle), static fn(): object => $connection->execute('DROP'), static fn(): object => $connection->execute('AFTER')] as $send) {
            try {
                $send();
                self::fail('The statement succeeded.');
            } catch (MnemicException) {
            }
        }
        self::assertSame([
            'BEGIN TRANSACTION true',
            'INSERT true',
            'COMMIT true',
            'SUBSCRIBE TO [A].[B] true',
            'UNSUBSCRIBE @id true',
            'BEGIN TRANSACTION true',
            'UPDATE true',
            'FAIL false',
            'ROLLBACK true',
        ], $seen);
    }
}
