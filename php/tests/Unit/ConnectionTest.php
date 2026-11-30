<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Tests\Unit;

use Mnemic\CancelHandle;
use Mnemic\Connection;
use Mnemic\ErrorClass;
use Mnemic\Exception\CancellationException;
use Mnemic\Exception\CancelledException;
use Mnemic\Exception\ConnectionClosedException;
use Mnemic\Exception\ConnectionFailedException;
use Mnemic\Exception\ConnectionLostException;
use Mnemic\Exception\InvalidOperationException;
use Mnemic\Exception\RequestTimeoutException;
use Mnemic\Exception\ServerException;
use Mnemic\Exception\SessionTerminatedException;
use Mnemic\Exception\TimeoutException;
use Mnemic\Exception\UserException;
use Mnemic\Exception\ValueException;
use Mnemic\OutcomeKind;
use Mnemic\Protocol\Row;
use Mnemic\Rows;
use Mnemic\SessionState;
use Mnemic\Statement;
use Mnemic\Tests\Support\EngineTestCase;

/**
 * A connection's statements over the wire to the in-process engine: outcomes and streamed rows, cancellation by the
 * committed-outcome rule, through a timeout, a handle or an iteration stopped early, the cancellation grace and the
 * cancelled-row bound, rows dropped unread, the heartbeat, pings, resets, the end of the stream and termination.
 */
final class ConnectionTest extends EngineTestCase
{
    /** The first row, leaving the iteration early as a `break` does. */
    private static function firstRow(Rows $rows): Row
    {
        foreach ($rows as $row) {
            return $row;
        }
        self::fail('The rows were empty.');
    }

    public function testAStatementReturnsItsOutcomeAndAQueryStreamsItsRows(): void
    {
        $connection = $this->connect();
        self::assertSame('0.0.0-engine', $connection->serverVersion());
        $outcome = $connection->execute('INSERT INTO [Shop].[Orders] ([Id]: @id)', ['id' => 7]);
        self::assertSame(OutcomeKind::Affected, $outcome->kind);
        self::assertSame(1, $outcome->affectedCount);
        $rows = $connection->query('FROM [Shop].[Orders]');
        self::assertSame(['Id'], $rows->columns());
        $ids = [];
        foreach ($rows as $row) {
            $ids[] = $row['Id'];
        }
        self::assertSame([1, 2, 3], $ids);
        self::assertSame(3, $rows->outcome()->rowCount);
        self::assertSame(3, $connection->execute('FROM [Shop].[Orders]')->rowCount);
        self::assertSame(0, $this->engine->cancels);
    }

    public function testAnIterationStoppedEarlyCancelsTheRestAndReportsAQuerysRowsAsCancelled(): void
    {
        $connection = $this->connect();
        $rows = $connection->query('PREFIX');
        self::assertSame(1, self::firstRow($rows)['Id']);
        // The loop's cleanup wrote the cancel and read nothing; `outcome` reads the rest of the answer.
        try {
            $rows->outcome();
            self::fail('A query stopped early reported an outcome.');
        } catch (CancelledException $error) {
            self::assertTrue($error->written);
            self::assertNull($error->server);
        }
        self::assertSame(1, $this->engine->cancels);
        self::assertSame(1, $connection->execute('NEXT')->affectedCount);
    }

    public function testACompletedWriteStoppedEarlyIsReportedWithItsOutcome(): void
    {
        $connection = $this->connect();
        $rows = $connection->query('RETURNING');
        self::firstRow($rows);
        $outcome = $rows->outcome();
        self::assertTrue($outcome->statementOutcome);
        self::assertSame(3, $outcome->rowCount);
    }

    public function testRowsArrivingAsAnIterationStopsAreDroppedRatherThanHeldAgainstTheCancelledRowBound(): void
    {
        $connection = $this->connect($this->options(cancelledRowBytes: 100));
        $rows = $connection->query('BURST 120000');
        self::firstRow($rows);
        self::assertTrue($rows->outcome()->statementOutcome);
        self::assertFalse($connection->isClosed());
    }

    public function testAWriteCancelledByItsTimeoutReturnsItsRowsWhenItCompleted(): void
    {
        $connection = $this->connect();
        $ids = [];
        foreach ($connection->query('RETURNING', timeout: 0.2) as $row) {
            $ids[] = $row['Id'];
        }
        self::assertSame([1, 2, 3], $ids);
    }

    public function testATimeoutCancelsAWrittenStatementWhoseCancellationErrorReportsIt(): void
    {
        $connection = $this->connect();
        try {
            $connection->execute('HANG', timeout: 0.2);
            self::fail('A statement past its timeout returned.');
        } catch (RequestTimeoutException $error) {
            self::assertTrue($error->written);
            self::assertInstanceOf(CancellationException::class, $error->server);
            self::assertSame('CANCELLED', $error->server->errorCode);
        }
        self::assertSame(1, $this->engine->cancels);
        self::assertSame(1, $connection->execute('NEXT')->affectedCount);
    }

    public function testAQuerysRowsCancelledByAHandleEndInACancellation(): void
    {
        $connection = $this->connect();
        $cancel = new CancelHandle();
        $rows = $connection->query('STREAM', cancel: $cancel);
        $read = new \ArrayObject();
        try {
            foreach ($rows as $row) {
                $read[] = $row;
                $cancel->cancel();
            }
            self::fail('Rows a handle cancelled ran to their end.');
        } catch (CancelledException $error) {
            self::assertNotInstanceOf(RequestTimeoutException::class, $error);
            self::assertSame(ErrorClass::Cancellation, $error->server?->errorClass);
        }
        self::assertCount(1, $read);
    }

    public function testAStatementGivenACancelledHandleIsNeverSent(): void
    {
        $connection = $this->connect();
        $cancel = new CancelHandle();
        $cancel->cancel();
        try {
            $connection->execute('INSERT', cancel: $cancel);
            self::fail('A cancelled statement was sent.');
        } catch (CancelledException $error) {
            self::assertFalse($error->written);
        }
        self::assertSame([], $this->engine->texts);
    }

    public function testACancelledAnswerThatNeverEndsClosesTheConnectionOnceTheGracePasses(): void
    {
        $connection = $this->connect($this->options(cancelGrace: 0.2));
        try {
            $connection->execute('DEAF', timeout: 0.1);
            self::fail('A statement whose answer never came returned.');
        } catch (ConnectionLostException $error) {
            self::assertInstanceOf(TimeoutException::class, $error->getPrevious());
        }
        self::assertTrue($connection->isClosed());
        $this->expectException(ConnectionClosedException::class);
        $connection->execute('NEXT');
    }

    public function testRowsHeldAfterACancelPastTheirBoundCloseTheConnectionWithAnUnknownOutcome(): void
    {
        $connection = $this->connect($this->options(cancelledRowBytes: 100));
        $cancel = new CancelHandle();
        $rows = $connection->query('FLOOD', cancel: $cancel);
        try {
            foreach ($rows as $row) {
                self::assertSame(1, $row['Id']);
                $cancel->cancel();
            }
            self::fail('Rows past the cancelled-row bound were held.');
        } catch (ConnectionLostException $error) {
            self::assertStringContainsString('100 bytes', $error->getMessage());
        }
        self::assertTrue($connection->isClosed());
    }

    public function testRowsDroppedUnreadAreReadToTheirEndWithoutACancel(): void
    {
        $connection = $this->connect();
        $rows = $connection->query('MANY 50');
        unset($rows);
        self::assertSame(1, $connection->execute('NEXT')->affectedCount);
        self::assertSame(0, $this->engine->cancels);
    }

    public function testRowsAreReadOnceAndTheirOutcomeWaitsForTheirEnd(): void
    {
        $connection = $this->connect();
        $rows = $connection->query('FROM [Shop].[Orders]');
        try {
            $rows->outcome();
            self::fail('An outcome was given before the rows were read.');
        } catch (InvalidOperationException) {
            self::assertCount(3, $rows->toList());
        }
        $this->expectException(InvalidOperationException::class);
        self::assertSame([], $rows->toList());
    }

    public function testAStatementAnsweredWithoutRowsHasItsOutcomeAtOnce(): void
    {
        $connection = $this->connect();
        $rows = $connection->query('INSERT');
        self::assertNull($rows->schema());
        self::assertSame([], $rows->toList());
        self::assertSame(1, $rows->outcome()->affectedCount);
    }

    public function testAnErrorEndingAnAnswerIsThrownWhereTheNextRowIsRead(): void
    {
        $connection = $this->connect();
        $this->engine->conflicts = 1;
        $read = new \ArrayObject();
        try {
            foreach ($connection->query('ROWSCONFLICT') as $row) {
                $read[] = $row;
            }
            self::fail('An answer that ended in an error ended quietly.');
        } catch (ServerException $error) {
            self::assertSame('TX_CONFLICT_FWW', $error->errorCode);
        }
        self::assertCount(1, $read);
    }

    public function testTheHeartbeatPingsWhileACallWaitsAndPingsReportTheirRoundTrip(): void
    {
        $connection = $this->connect($this->options(heartbeatInterval: 0.1));
        $subscription = $connection->subscribe('SUBSCRIBE TO [Shop].[Orders]');
        self::assertNull($subscription->next(0.45));
        self::assertGreaterThanOrEqual(3, $this->engine->pings);
        self::assertGreaterThan(0.0, $connection->ping(1.0));
    }

    public function testAPingNotAnsweredInTimeFails(): void
    {
        $connection = $this->connect();
        $this->engine->mutePings = true;
        $this->expectException(TimeoutException::class);
        $connection->ping(0.1);
    }

    public function testAResetClearsTheSessionAndOneTheServerRefusesClosesTheConnection(): void
    {
        $connection = $this->connect();
        $connection->execute('SET STATEMENT TIMEOUT 5');
        self::assertTrue($connection->sessionState()->has(SessionState::SETTINGS));
        $connection->reset(1.0);
        self::assertTrue($connection->sessionState()->isEmpty());
        $this->engine->failReset = true;
        try {
            $connection->reset(1.0);
            self::fail('A refused reset left the connection open.');
        } catch (ServerException) {
            self::assertTrue($connection->isClosed());
        }
    }

    public function testATerminatedSessionFailsItsStatementAndEveryLaterOne(): void
    {
        $connection = $this->connect();
        try {
            $connection->execute('TERMINATE');
            self::fail('A terminated session answered.');
        } catch (SessionTerminatedException) {
            self::assertTrue($connection->isClosed());
        }
        $this->expectException(SessionTerminatedException::class);
        $connection->execute('NEXT');
    }

    public function testAStreamTheServerEndedUnderAStatementLeavesItsOutcomeUnknown(): void
    {
        $connection = $this->connect();
        try {
            $connection->execute('DROP');
            self::fail('A statement the stream ended under returned.');
        } catch (ConnectionLostException) {
            self::assertTrue($connection->isClosed());
        }
    }

    public function testAStreamTheServerEndedBeforeAStatementWasWrittenFailsItAsNeverSent(): void
    {
        $connection = $this->connect();
        $this->engine->connections[0]->close();
        usleep(50_000);
        $this->expectException(ConnectionClosedException::class);
        $connection->execute('NEXT');
    }

    public function testAConnectNotAnsweredInTimeFailsWithATimeout(): void
    {
        $this->engine->muteConnect = true;
        try {
            $this->connect($this->options(connectAnswerTimeout: 0.2));
            self::fail('A Connect without an answer connected.');
        } catch (ConnectionFailedException $error) {
            self::assertInstanceOf(TimeoutException::class, $error->getPrevious());
        }
    }

    public function testAServerThatIsNotListeningFailsTheConnection(): void
    {
        $listener = stream_socket_server('tcp://127.0.0.1:0');
        self::assertIsResource($listener);
        $name = (string) stream_socket_get_name($listener, false);
        fclose($listener);
        $this->expectException(ConnectionFailedException::class);
        Connection::connect('tcp://app:secret@' . $name . '/shop', $this->options());
    }

    public function testAStatementObjectCarriesItsParametersAndRefusesOnesBoundTwice(): void
    {
        $connection = $this->connect();
        self::assertSame(1, $connection->execute(Statement::of('INSERT @a', ['a' => 1]), ['b' => 2])->affectedCount);
        try {
            $connection->execute(Statement::of('INSERT @a', ['a' => 1]), ['a' => 2]);
            self::fail('A parameter bound twice was sent.');
        } catch (ValueException) {
            self::assertSame(['INSERT @a'], $this->engine->texts);
        }
        $this->expectException(ValueException::class);
        $connection->execute('INSERT @a', ['a' => []]);
    }

    public function testAServerErrorIsThrownAsItsClass(): void
    {
        $connection = $this->connect();
        try {
            $connection->execute('FAIL');
            self::fail('A failed statement returned.');
        } catch (UserException $error) {
            self::assertSame('COLLECTION_NOT_FOUND', $error->errorCode);
            self::assertSame(ErrorClass::User, $error->errorClass);
        }
    }

    public function testAClosedConnectionRefusesStatements(): void
    {
        $connection = $this->connect();
        $connection->close();
        $connection->close();
        self::assertTrue($connection->isClosed());
        $this->expectException(ConnectionClosedException::class);
        $connection->execute('NEXT');
    }
}
