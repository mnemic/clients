<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Tests\Integration;

use Mnemic\Connection;
use Mnemic\ConnectionOptions;
use Mnemic\Exception\BatchException;
use Mnemic\Exception\CancelledException;
use Mnemic\Exception\RequestTimeoutException;
use Mnemic\Isolation;
use Mnemic\Pool;
use Mnemic\PoolOptions;
use Mnemic\Protocol\ChangeNotification;
use Mnemic\Protocol\ChangeType;
use Mnemic\RetryPolicy;
use Mnemic\SessionState;
use Mnemic\Transaction;
use Mnemic\TransactionOptions;
use Mnemic\Transport\RevoltWaiter;
use Revolt\EventLoop;

/**
 * The client's workloads against a live server: a large result streamed without holding it, an iteration stopped
 * early mid-stream with the committed outcome, a pipelined batch and one that rolls back, a transaction that retries
 * a real conflict, a change notification, a pool that resets a session on its return, a transaction begun on a lease
 * that ends with it and leaves the next holder's transaction on the same connection untouched, two fibers on two
 * connections at once, and a fiber that leaves its loop over rows early, or drops them, keeping its connection, where
 * PHP 8.3 lets the generator's cleanup and the destructor switch no fiber.
 */
final class WorkloadTest extends IntegrationTestCase
{
    private const array ITEMS = [
        'BEGIN MIGRATION 0',
        'CREATE COLLECTION [App].[Items] WITH SCHEMA ([Id] INT32 PRIMARY KEY, [Text] STRING NOT NULL)',
        'COMMIT MIGRATION',
    ];

    public function testALargeResultStreamsWithoutTheClientHoldingIt(): void
    {
        $connection = $this->prepared('php_stream', self::ITEMS);
        $count = 4000;
        $size = 8192;
        $text = str_repeat('x', $size);
        for ($start = 0; $start < $count; $start += 200) {
            $statements = [];
            foreach (range($start, $start + 199) as $id) {
                $statements[] = \Mnemic\Statement::of('INSERT INTO [App].[Items] ([Id]: @id, [Text]: @text)', ['id' => $id, 'text' => $text]);
            }
            $connection->batch($statements);
        }
        gc_collect_cycles();
        $before = memory_get_usage();
        $peak = 0;
        $read = 0;
        foreach ($connection->query('FROM [App].[Items] ORDER BY [Id]') as $row) {
            self::assertSame($read, $row['Id']);
            self::assertIsString($row['Text']);
            self::assertSame($size, \strlen($row['Text']));
            $read++;
            if ($read % 250 === 0) {
                $peak = max($peak, memory_get_usage());
            }
        }
        self::assertSame($count, $read);
        $grown = $peak - $before;
        self::assertLessThan(intdiv($count * $size, 4), $grown, \sprintf('The memory grew by %d bytes while %d bytes of rows streamed.', $grown, $count * $size));
    }

    public function testAnIterationStoppedEarlyCancelsAQueryAndReportsACompletedWritesOutcome(): void
    {
        $connection = $this->prepared('php_midstream', self::ITEMS);
        $documents = [];
        for ($id = 1; $id <= 1000; $id++) {
            $documents[] = '([Id]: ' . $id . ', [Text]: @text)';
        }
        // Eight megabytes of RETURNING rows, so the iteration stops long before their end arrives.
        $write = $connection->query('INSERT INTO [App].[Items] (' . implode(', ', $documents) . ') RETURNING [Id], [Text]', ['text' => str_repeat('r', 8192)]);
        foreach ($write as $row) {
            self::assertSame(1, $row['Id']);
            break;
        }
        $outcome = $write->outcome();
        self::assertTrue($outcome->statementOutcome);
        self::assertSame(1000, $outcome->rowCount);
        self::assertSame(1000, $connection->execute('FROM [App].[Items]')->rowCount);

        $query = $connection->query('FROM SERIES 1 TO 5000000 [s]');
        $read = 0;
        foreach ($query as $row) {
            self::assertNotNull($row['Value']);
            if (++$read === 10) {
                break;
            }
        }
        try {
            $query->outcome();
            self::fail('A query stopped early reported an outcome.');
        } catch (CancelledException $error) {
            self::assertTrue($error->written);
        }
        self::assertGreaterThan(0.0, $connection->ping(5.0));
    }

    public function testAPipelinedBatchCommitsAndOneThatFailsCommitsNothing(): void
    {
        $connection = $this->prepared('php_batch', self::ITEMS);
        $statements = [];
        for ($id = 1; $id <= 150; $id++) {
            $statements[] = \Mnemic\Statement::of('INSERT INTO [App].[Items] ([Id]: @id, [Text]: @text)', ['id' => $id, 'text' => 't']);
        }
        self::assertCount(150, $connection->batch($statements, Isolation::Snapshot));
        try {
            $connection->batch(["INSERT INTO [App].[Items] ([Id]: 1000, [Text]: 'new')", "INSERT INTO [App].[Items] ([Id]: 1, [Text]: 'again')"]);
            self::fail('A batch with a duplicate key committed.');
        } catch (BatchException $error) {
            self::assertSame(1, $error->index);
        }
        self::assertSame(150, $connection->execute('FROM [App].[Items]')->rowCount);
        self::assertSame([], $connection->batch([]));
    }

    /** A failed read leaves the transaction to commit, unlike a failed write, so the `COMMIT` behind it must not be sent. */
    public function testABatchWhoseReadFailsInFrontOfItsOwnCommitSavesNothing(): void
    {
        $connection = $this->prepared('php_batch_read', self::ITEMS);
        $connection->execute(self::item(1));
        for ($round = 0; $round < 20; $round++) {
            $stopped = self::stopped(static fn(): array => $connection->batch([self::item(2), "FROM [App].[Items] SELECT CAST('x' AS INT32) AS [N]", 'COMMIT']));
            self::assertSame(1, $stopped->index);
            self::assertSame(1, $connection->execute('FROM [App].[Items]')->rowCount, 'round ' . $round);
        }
    }

    public function testABatchThatTimesOutBehindItsOwnCommitSaysWhatItSaved(): void
    {
        $connection = $this->prepared('php_batch_timeout', self::ITEMS);
        $slow = 'FROM SERIES 0 TO 2000000000 [s] WHERE [Value] < 0 SELECT COUNT(*) AS [N]';
        $stopped = self::stopped(static fn(): array => $connection->batch([self::item(1), 'COMMIT', 'BEGIN TRANSACTION', self::item(2), $slow], timeout: 0.5));
        self::assertSame(4, $stopped->index);
        self::assertCount(4, $stopped->outcomes);
        self::assertInstanceOf(RequestTimeoutException::class, $stopped->getPrevious());
        self::assertTrue($connection->sessionState()->isEmpty());
        self::assertSame(1, $connection->execute('FROM [App].[Items]')->rowCount);
    }

    public function testABatchMayEndItsTransactionItself(): void
    {
        $connection = $this->prepared('php_batch_ends', self::ITEMS);
        $connection->batch([self::item(1), 'COMMIT']);
        $connection->batch([self::item(2), 'COMMIT', self::item(3)]);
        $connection->batch([self::item(4), 'ROLLBACK', 'BEGIN TRANSACTION', self::item(5)]);
        self::assertSame(4, $connection->execute('FROM [App].[Items]')->rowCount);
        $create = 'CREATE COLLECTION [App].[InABatch] WITH SCHEMA ([Id] INT32 PRIMARY KEY)';
        $connection->batch(['COMMIT', 'BEGIN MIGRATION 1', $create, 'ABORT MIGRATION']);
        $connection->batch(['COMMIT', 'BEGIN MIGRATION 1', $create, 'COMMIT MIGRATION']);
        self::assertSame(0, $connection->execute('FROM [App].[InABatch]')->rowCount);
    }

    private static function item(int $id): string
    {
        return "INSERT INTO [App].[Items] ([Id]: {$id}, [Text]: 'batch')";
    }

    /**
     * @param \Closure(): mixed $batch
     */
    private static function stopped(\Closure $batch): BatchException
    {
        try {
            $batch();
        } catch (BatchException $error) {
            return $error;
        }
        self::fail('The batch succeeded.');
    }

    public function testATransactionFunctionRunsAgainAfterARealConflict(): void
    {
        $database = $this->database('php_retry');
        $connection = $this->connect($database);
        foreach ([...self::ITEMS, "INSERT INTO [App].[Items] ([Id]: 1, [Text]: 'start')"] as $statement) {
            $connection->execute($statement);
        }
        $rival = $this->connect($database);
        $runs = 0;
        $connection->runTransaction(static function (Transaction $transaction) use (&$runs, $rival): void {
            $runs++;
            self::assertCount(1, $transaction->query('FROM [App].[Items] WHERE [Id] = 1')->toList());
            if ($runs === 1) {
                // Another session commits a write to the same document after this transaction began.
                $rival->execute("UPDATE [App].[Items] SET ([Text]: 'rival') WHERE [Id] = 1");
            }
            $transaction->execute("UPDATE [App].[Items] SET ([Text]: 'mine') WHERE [Id] = 1");
        }, new TransactionOptions(Isolation::Serializable, new RetryPolicy(5, 0.01, 0.05)));
        self::assertSame(2, $runs);
        self::assertSame('mine', $connection->query('FROM [App].[Items] WHERE [Id] = 1')->toList()[0]['Text']);
    }

    public function testAChangeNotificationArrives(): void
    {
        $database = $this->database('php_notify');
        $watcher = $this->connect($database);
        foreach (self::ITEMS as $statement) {
            $watcher->execute($statement);
        }
        $subscription = $watcher->subscribe('SUBSCRIBE TO [App].[Items]');
        $writer = $this->connect($database);
        $writer->execute("INSERT INTO [App].[Items] ([Id]: 42, [Text]: 'hello')");
        $notification = $subscription->next(10.0);
        self::assertInstanceOf(ChangeNotification::class, $notification);
        self::assertSame(42, $notification->key);
        self::assertSame(ChangeType::Insert, $notification->changeType);
        self::assertSame('[App].[Items]', $notification->collection);
        $subscription->close();
        self::assertTrue($subscription->isEnded());

        // A subscription to one document's key, and one to the documents a predicate selects.
        $byKey = $watcher->subscribe('SUBSCRIBE TO [App].[Items] WHERE [Id] = @id', ['id' => 7]);
        $byText = $watcher->subscribe("SUBSCRIBE TO [App].[Items] WHERE [Text] = 'wanted'");
        $writer->execute("INSERT INTO [App].[Items] ([Id]: 6, [Text]: 'other')");
        $writer->execute("INSERT INTO [App].[Items] ([Id]: 7, [Text]: 'seven')");
        $writer->execute("INSERT INTO [App].[Items] ([Id]: 8, [Text]: 'wanted')");
        $seven = $byKey->next(10.0);
        self::assertInstanceOf(ChangeNotification::class, $seven);
        self::assertSame(7, $seven->key);
        $wanted = $byText->next(10.0);
        self::assertInstanceOf(ChangeNotification::class, $wanted);
        self::assertSame(8, $wanted->key);
        self::assertNull($byKey->next(0.3));
        self::assertNull($byText->next(0.3));
    }

    public function testAPoolResetsASessionThatHoldsStateOnItsReturn(): void
    {
        $database = $this->database('php_pool');
        $setup = $this->connect($database);
        foreach (self::ITEMS as $statement) {
            $setup->execute($statement);
        }
        $pool = new Pool(self::url($database), new PoolOptions(maxConnections: 1));
        $lease = $pool->acquire();
        $lease->execute('BEGIN TRANSACTION');
        $lease->execute("INSERT INTO [App].[Items] ([Id]: 7, [Text]: 'uncommitted')");
        self::assertTrue($lease->sessionState()->has(SessionState::TRANSACTION));
        $lease->release();
        $again = $pool->acquire();
        self::assertTrue($again->sessionState()->isEmpty());
        self::assertSame(0, $again->execute('FROM [App].[Items]')->rowCount);
        $again->release();
        self::assertSame(1, $pool->stats()->idle);
        $pool->close();
    }

    public function testATransactionBegunOnALeaseEndsWithTheLease(): void
    {
        $database = $this->database('php_leasetx');
        $setup = $this->connect($database);
        foreach (self::ITEMS as $statement) {
            $setup->execute($statement);
        }
        $pool = new Pool(self::url($database), new PoolOptions(maxConnections: 1));
        $lease = $pool->acquire();
        $connection = self::connectionOf($lease);
        $transaction = $lease->begin();
        $transaction->execute("INSERT INTO [App].[Items] ([Id]: 1, [Text]: 'first')");
        $lease->release();
        $next = $pool->acquire();
        self::assertSame($connection, self::connectionOf($next), 'the next holder runs on the same connection');
        $next->execute('BEGIN TRANSACTION');
        $next->execute("INSERT INTO [App].[Items] ([Id]: 2, [Text]: 'next')");
        try {
            $transaction->execute("INSERT INTO [App].[Items] ([Id]: 3, [Text]: 'late')");
            self::fail('The transaction of a lease given back ran a statement.');
        } catch (\Mnemic\Exception\InvalidOperationException) {
        }
        try {
            // Sent, this COMMIT would commit the next holder's transaction.
            $transaction->commit();
            self::fail('The transaction of a lease given back committed.');
        } catch (\Mnemic\Exception\InvalidOperationException) {
        }
        $transaction->rollback();
        unset($transaction);
        self::assertTrue($next->sessionState()->has(SessionState::TRANSACTION), "the next holder's transaction runs on");
        $next->execute('ROLLBACK');
        self::assertSame(0, $next->execute('FROM [App].[Items]')->rowCount);
        $next->release();
        $pool->close();
    }

    public function testTwoFibersRunSideBySideOnTwoConnectionsOfTheLoop(): void
    {
        $database = $this->database('php_fibers');
        $this->connect($database)->execute('LIST DATABASE');
        $options = new ConnectionOptions(waiter: new RevoltWaiter());
        $url = self::url($database);
        $order = [];
        $failures = [];
        EventLoop::queue(static function () use ($url, $options, &$order, &$failures): void {
            try {
                $connection = Connection::connect($url, $options);
                try {
                    $connection->execute('FROM SERIES 0 TO 2000000000 [s] WHERE [Value] < 0 SELECT COUNT(*) AS [Count]', timeout: 0.5);
                } catch (CancelledException) {
                    $order[] = 'slow';
                }
                $connection->close();
            } catch (\Throwable $error) {
                $failures[] = $error;
            }
        });
        EventLoop::queue(static function () use ($url, $options, &$order, &$failures): void {
            try {
                $connection = Connection::connect($url, $options);
                for ($index = 0; $index < 5; $index++) {
                    $connection->ping(5.0);
                }
                $order[] = 'quick';
                $connection->close();
            } catch (\Throwable $error) {
                $failures[] = $error;
            }
        });
        EventLoop::run();
        self::assertSame([], $failures);
        self::assertSame(['quick', 'slow'], $order);
    }

    public function testAFiberThatLeavesItsRowsEarlyOrDropsThemKeepsItsConnection(): void
    {
        $database = $this->database('php_fiber_rows');
        $url = self::url($database);
        $results = [];
        $failures = [];
        EventLoop::queue(static function () use ($url, &$results, &$failures): void {
            try {
                $connection = Connection::connect($url, new ConnectionOptions(waiter: new RevoltWaiter()));
                $rows = $connection->query('FROM SERIES 0 TO 1000000 [s] SELECT [Value]');
                foreach ($rows as $row) {
                    if ($row['Value'] === 3) {
                        break;
                    }
                }
                try {
                    $rows->outcome();
                } catch (CancelledException) {
                    $results[] = 'cancelled';
                }
                $dropped = $connection->query('FROM SERIES 0 TO 1000 [s] SELECT [Value]');
                unset($dropped, $rows);
                $results[] = $connection->isClosed() ? 'closed' : 'open';
                $results[] = $connection->execute('FROM SERIES 0 TO 3 [s] SELECT [Value]')->rowCount;
                $connection->close();
            } catch (\Throwable $error) {
                $failures[] = $error;
            }
        });
        EventLoop::run();
        self::assertSame([], $failures);
        self::assertSame(['cancelled', 'open', 3], $results);
    }

    /** The connection a lease holds, which the lease gives out to no caller: only a test looks at it. */
    private static function connectionOf(\Mnemic\Lease $lease): Connection
    {
        $connection = (new \ReflectionProperty(\Mnemic\Lease::class, 'connection'))->getValue($lease);
        self::assertInstanceOf(Connection::class, $connection);
        return $connection;
    }
}
