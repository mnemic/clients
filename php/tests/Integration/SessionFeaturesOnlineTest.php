<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Tests\Integration;

use Mnemic\Connection;
use Mnemic\ConnectionOptions;
use Mnemic\Exception\ServerException;
use Mnemic\Exception\TransactionOutcomeUnknownException;
use Mnemic\Exception\UserException;
use Mnemic\Lease;
use Mnemic\Pool;
use Mnemic\PoolOptions;
use Mnemic\SessionParameter;
use Mnemic\Statement;
use Mnemic\StatementAnswer;
use Mnemic\Transaction;
use PHPUnit\Framework\Attributes\DataProvider;

/**
 * Session parameters at connect, statement answers, unknown commit outcomes and a pool's ended connections, against a
 * live server.
 */
final class SessionFeaturesOnlineTest extends IntegrationTestCase
{
    public function testAPoolReturnsEachSessionToItsParametersAnOptionalOneTheServerDoesNotKnowLeftOut(): void
    {
        $options = new ConnectionOptions(sessionParameters: [
            new SessionParameter('slow_query_threshold', '250ms'),
            new SessionParameter('kit.unknown', 'x', true),
        ]);
        $pool = new Pool(self::url($this->database('php_features')), new PoolOptions($options, maxConnections: 1));
        for ($run = 0; $run < 2; $run++) {
            $lease = $pool->acquire();
            self::assertSame(['250ms', 'connect'], self::shown($lease));
            $lease->execute("SET slow_query_threshold = '1s'");
            self::assertNotSame(['250ms', 'connect'], self::shown($lease));
            $lease->release();
        }
        $pool->close();
    }

    /**
     * @return array<string, array{SessionParameter, string}>
     */
    public static function refused(): array
    {
        return [
            'a parameter the database does not have' => [new SessionParameter('kit.unknown', 'x'), 'UNKNOWN_OBJECT'],
            'a value it does not take' => [new SessionParameter('slow_query_threshold', 'soon'), 'INVALID_VALUE'],
        ];
    }

    #[DataProvider('refused')]
    public function testARequiredParameterTheServerRefusesFailsTheConnect(SessionParameter $parameter, string $code): void
    {
        try {
            $this->connect('', new ConnectionOptions(sessionParameters: [$parameter]));
            self::fail('The connect succeeded.');
        } catch (UserException $error) {
            self::assertSame($code, $error->errorCode);
        }
    }

    public function testEveryKindOfWorkRunsAsBeforeItsAnswersToldOfWithoutValuesFromAServerWithoutPlugins(): void
    {
        /** @var list<StatementAnswer> $seen */
        $seen = [];
        $shop = $this->prepared('php_features', self::ITEMS);
        $connection = $this->connect($shop->database(), new ConnectionOptions(
            onStatementAnswered: static function (StatementAnswer $answer) use (&$seen): void {
                $seen[] = $answer;
            },
            reportUnknownCommitOutcomes: true,
        ));
        $insert = 'INSERT INTO [Kit].[Items] ([Id]: @id)';
        $connection->execute($insert, ['id' => 1]);
        $connection->runTransaction(static fn(Transaction $transaction): object => $transaction->execute($insert, ['id' => 2]));
        $connection->batch([new Statement($insert, ['id' => 3])]);
        try {
            $connection->execute($insert, ['id' => 1]);
            self::fail('The key was inserted twice.');
        } catch (ServerException $error) {
            self::assertNotInstanceOf(TransactionOutcomeUnknownException::class, $error);
            self::assertSame('UNIQUE_VIOLATION', $error->errorCode);
        }
        $own = ['BEGIN TRANSACTION true', $insert . ' true', 'COMMIT true'];
        self::assertSame(
            [$insert . ' true', ...$own, ...$own, $insert . ' false'],
            array_map(static fn(StatementAnswer $answer): string => $answer->mql . ($answer->succeeded ? ' true' : ' false'), $seen),
        );
        self::assertSame([[]], array_values(array_unique(array_column($seen, 'annotations'), \SORT_REGULAR)));
    }

    public function testAPoolNeverLeasesAConnectionWhoseSessionTheServerEndedWhileIdle(): void
    {
        $database = $this->database('php_features');
        $pool = new Pool(self::url($database), new PoolOptions(maxConnections: 1));
        $lease = $pool->acquire();
        self::shown($lease);
        $lease->release();
        $this->connect()->execute('REOPEN DATABASE [' . $database . ']');
        $runs = 0;
        // At most one run meets the end, and its transaction then commits on another connection.
        $pool->runTransaction(static function (Transaction $transaction) use (&$runs): void {
            $runs++;
            $transaction->execute('SHOW slow_query_threshold');
        });
        self::assertContains($runs, [1, 2]);
        $pool->close();
    }

    private const array ITEMS = [
        'BEGIN MIGRATION 0',
        'CREATE COLLECTION [Kit].[Items] WITH SCHEMA ([Id] INT32 PRIMARY KEY)',
        'COMMIT MIGRATION',
    ];

    /**
     * The value and the source `SHOW` reports of `slow_query_threshold`.
     *
     * @return list<mixed>
     */
    private static function shown(Connection|Lease $session): array
    {
        foreach ($session->query('SHOW slow_query_threshold') as $row) {
            return [$row['Value'], $row['Source']];
        }
        self::fail('SHOW reported nothing.');
    }
}
