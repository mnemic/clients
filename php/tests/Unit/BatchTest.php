<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Tests\Unit;

use Mnemic\Exception\BatchException;
use Mnemic\Exception\RequestTimeoutException;
use Mnemic\Exception\UserException;
use Mnemic\Exception\ValueException;
use Mnemic\Isolation;
use Mnemic\Protocol\Opcode;
use Mnemic\Statement;
use Mnemic\Tests\Support\EngineTestCase;

/**
 * Batches by the recipe of the requests page: every statement checked before anything is sent, BEGIN and its answer,
 * the statements pipelined behind it within the pending-request window, COMMIT once every answer succeeded, and at
 * the first failure the unwritten statements withdrawn, the written ones cancelled and the transaction rolled back.
 */
final class BatchTest extends EngineTestCase
{
    public function testABatchPipelinesItsStatementsBehindItsBeginAndCommits(): void
    {
        $connection = $this->connect();
        $outcomes = $connection->batch(['INSERT 1', Statement::of('INSERT @v', ['v' => 2]), 'FROM [a].[b]'], Isolation::Snapshot);
        self::assertCount(3, $outcomes);
        self::assertSame(3, $outcomes[2]->rowCount);
        self::assertSame(['BEGIN', 'INSERT', 'INSERT', 'FROM', 'COMMIT'], $this->engine->commands());
        self::assertSame('BEGIN TRANSACTION ISOLATION SNAPSHOT', $this->engine->texts[0]);
    }

    public function testAnEmptyBatchSendsNothing(): void
    {
        $connection = $this->connect();
        self::assertSame([], $connection->batch([]));
        self::assertSame([], $this->engine->texts);
    }

    public function testAStatementTheClientRefusesStopsTheBatchBeforeAnythingIsSent(): void
    {
        $connection = $this->connect();
        try {
            $connection->batch(['INSERT', Statement::of('INSERT @bad', ['bad' => []])]);
            self::fail('A batch with a statement the client cannot send ran.');
        } catch (BatchException $error) {
            self::assertSame(1, $error->index);
            self::assertInstanceOf(ValueException::class, $error->getPrevious());
        }
        self::assertSame([], $this->engine->texts);
    }

    public function testTheFirstFailureStopsTheBatchAndRollsItBack(): void
    {
        $connection = $this->connect();
        try {
            $connection->batch(['INSERT', 'FAIL', 'INSERT']);
            self::fail('A batch whose statement failed committed.');
        } catch (BatchException $error) {
            self::assertSame(1, $error->index);
            self::assertCount(1, $error->outcomes);
            self::assertInstanceOf(UserException::class, $error->getPrevious());
        }
        self::assertSame('ROLLBACK', $this->engine->commands()[\count($this->engine->commands()) - 1]);
        self::assertNotContains('COMMIT', $this->engine->commands());
    }

    public function testATimeoutWithdrawsTheStatementsNotWrittenAndCancelsTheWrittenOnes(): void
    {
        $connection = $this->connect();
        $statements = array_merge(['HANG'], array_fill(0, 69, 'INSERT'));
        try {
            $connection->batch($statements, timeout: 0.3);
            self::fail('A batch past its timeout committed.');
        } catch (RequestTimeoutException $error) {
            self::assertTrue($error->written);
        }
        $executes = array_values(array_filter($this->engine->connections[0]->received, static fn(int $opcode): bool => $opcode === Opcode::ExecuteMql->value));
        // BEGIN, the 64 statements the window held, and the ROLLBACK; the six behind them were withdrawn unwritten.
        self::assertCount(66, $executes);
        self::assertSame(['BEGIN', 'HANG', 'ROLLBACK'], $this->engine->commands());
        self::assertSame(1, $connection->execute('INSERT')->affectedCount);
    }
}
