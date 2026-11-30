<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Tests\Unit;

use Mnemic\ErrorClass;
use Mnemic\Exception\ConnectionClosedException;
use Mnemic\Exception\ConnectionLostException;
use Mnemic\Exception\InvalidOperationException;
use Mnemic\Exception\SessionTerminatedException;
use Mnemic\Exception\ValueException;
use Mnemic\Protocol\ClientProtocol;
use Mnemic\Protocol\ConnectionState;
use Mnemic\Protocol\Event\ConnectionClosed;
use Mnemic\Protocol\Event\RequestFailed;
use Mnemic\Protocol\Event\RouteClosed;
use Mnemic\Protocol\MqlOk;
use Mnemic\Protocol\Pong;
use Mnemic\Protocol\RequestOptions;
use Mnemic\Protocol\ResultEnd;
use Mnemic\Protocol\SubscriptionKind;
use Mnemic\SessionState;
use Mnemic\Telemetry\ErrorType;
use Mnemic\Tests\Support\Harness;
use PHPUnit\Framework\Attributes\DataProvider;
use PHPUnit\Framework\TestCase;

/**
 * The rules of the core the kit's scenarios leave out: identifiers, the pending-request window, the frame size limits,
 * cancellation, what a request the transport never took fails with, session state and the subscription routes.
 */
final class ClientProtocolTest extends TestCase
{
    public function testIdentifiersCountFromOneAcrossEveryRequestAndARefusedRequestTakesNone(): void
    {
        $harness = new Harness();
        self::assertSame(1, $harness->connect());
        try {
            $harness->execute("FROM \xFF");
            self::fail('Text that is not UTF-8 was sent.');
        } catch (ValueException) {
            self::assertSame(2, $harness->core->resetSession());
        }
        self::assertSame(3, $harness->execute());
        self::assertSame(3, $harness->core->pendingRequests());
    }

    public function testTheWindowHoldsSixtyFourRequestsAndTheRestWaitForRoom(): void
    {
        $harness = new Harness();
        $harness->connected();
        for ($index = 0; $index < 65; $index++) {
            $harness->execute();
        }
        self::assertSame(range(2, 65), array_column(Harness::frames($harness->written()), 1));
        self::assertSame(65, $harness->core->pendingRequests());
        $harness->server(Harness::mqlOk(2));
        self::assertSame([[0xA0, 66]], Harness::frames($harness->written()));
    }

    public function testTheWindowHoldsSixteenMebibytesOfBodies(): void
    {
        $harness = new Harness();
        $harness->connected();
        $text = 'FROM [a].[b] -- ' . str_repeat('x', 9_000_000);
        $first = $harness->execute($text);
        $second = $harness->execute($text);
        self::assertSame(1, substr_count($harness->written(), $text));
        $harness->server(Harness::mqlOk($first));
        self::assertSame(1, substr_count($harness->written(), $text));
        self::assertSame(1, $harness->core->pendingRequests());
        self::assertSame(3, $second);
    }

    public function testAFrameIsLimitedTo16KibUntilAConnectSucceeded(): void
    {
        $harness = new Harness();
        $harness->connect();
        try {
            $harness->execute('FROM [a].[b] -- ' . str_repeat('x', 16_384));
            self::fail('A frame over the limit before Connect was queued.');
        } catch (ValueException) {
            $harness->written();
        }
        $harness->server(Harness::connectOk(1));
        self::assertSame(2, $harness->execute('FROM [a].[b] -- ' . str_repeat('x', 16_384)));
    }

    public function testCancellationIsRefusedBeforeAConnectAndFollowsTheRequestIntoTheWindow(): void
    {
        $harness = new Harness();
        $harness->connect();
        try {
            $harness->core->cancel(1);
            self::fail('A CancelRequest before Connect was queued.');
        } catch (InvalidOperationException) {
            $harness->server(Harness::connectOk(1));
        }
        self::assertFalse($harness->core->cancel(1));
        for ($index = 0; $index < 65; $index++) {
            $harness->execute();
        }
        $harness->written();
        self::assertTrue($harness->core->cancel(66));
        self::assertFalse($harness->core->cancel(66));
        self::assertSame('', $harness->written());
        $harness->server(Harness::mqlOk(2));
        self::assertSame([[0xA0, 66], [0x62, 66]], Harness::frames($harness->written()));
    }

    public function testARequestWaitingForRoomIsWithdrawnAndNeverWritten(): void
    {
        $harness = new Harness();
        $harness->connected();
        for ($index = 0; $index < 65; $index++) {
            $harness->execute();
        }
        $harness->written();
        self::assertFalse($harness->core->withdraw(2));
        self::assertTrue($harness->core->withdraw(66));
        self::assertFalse($harness->core->withdraw(66));
        self::assertSame(64, $harness->core->pendingRequests());
        $harness->server(Harness::mqlOk(2));
        self::assertSame('', $harness->written());
        self::assertSame([], $harness->failures());
    }

    public function testAStatementIsRefusedForWhatItHoldsBeforeWhetherItsConnectionEnded(): void
    {
        $harness = new Harness();
        $harness->connected();
        $harness->eof();
        try {
            $harness->execute("FROM \xFF");
            self::fail('Text that is not UTF-8 was refused as the end of the connection.');
        } catch (ValueException) {
            $this->expectException(ConnectionClosedException::class);
            $harness->execute();
        }
    }

    public function testCheckRefusesWhatExecuteWouldWithoutQueuingOrTakingAnIdentifier(): void
    {
        $harness = new Harness();
        $harness->connected();
        $harness->core->check('FROM [Kit].[Scalars] WHERE [Id] = @id', ['id' => 7]);
        foreach ([["FROM \xFF", []], ['FROM [a].[b]', ['bad' => []]], ['FROM [a].[b] -- ' . str_repeat('x', 16_777_216), []]] as [$mql, $parameters]) {
            try {
                $harness->core->check($mql, $parameters);
                self::fail('A statement execute refuses passed the check.');
            } catch (ValueException) {
                self::assertSame('', $harness->written());
            }
        }
        self::assertSame(0, $harness->core->pendingRequests());
        self::assertSame(2, $harness->execute());
    }

    public function testARequestTheTransportNeverTookNeverRan(): void
    {
        $harness = new Harness();
        $harness->connected();
        $written = $harness->execute();
        $harness->written();
        $queued = $harness->execute();
        $failures = [];
        foreach ($harness->core->receiveEof() as $event) {
            if ($event instanceof RequestFailed) {
                $failures[$event->requestId] = $event;
            }
        }
        self::assertTrue($failures[$written]->written);
        self::assertInstanceOf(ConnectionLostException::class, $failures[$written]->error);
        self::assertFalse($failures[$queued]->written);
        self::assertInstanceOf(ConnectionClosedException::class, $failures[$queued]->error);
        self::assertSame([], $harness->core->receiveEof());
        $this->expectException(ConnectionClosedException::class);
        $harness->execute();
    }

    public function testATransportFailureLeavesWrittenRequestsUnknownWithItsCause(): void
    {
        $harness = new Harness();
        $harness->connected();
        $request = $harness->execute();
        $harness->written();
        $cause = new \RuntimeException('reset by peer');
        $events = $harness->core->connectionLost($cause);
        $failure = $events[0];
        self::assertInstanceOf(RequestFailed::class, $failure);
        self::assertSame($request, $failure->requestId);
        self::assertInstanceOf(ConnectionLostException::class, $failure->error);
        self::assertSame($cause, $failure->error->getPrevious());
        self::assertInstanceOf(ConnectionClosed::class, $events[1]);
        self::assertSame(ConnectionState::Closed, $harness->core->state());
    }

    public function testASessionIsDirtyOnceAnAnswerReportedStateUntilAResetClearsIt(): void
    {
        $harness = new Harness();
        $harness->connected();
        $set = $harness->execute('SET STATEMENT TIMEOUT \'30s\'');
        $harness->server(Harness::mqlOk($set, state: SessionState::SETTINGS));
        $read = $harness->execute();
        $harness->server(Harness::mqlOk($read));
        self::assertTrue($harness->core->sessionState()->isEmpty());
        self::assertTrue($harness->core->isSessionDirty());
        $reset = $harness->core->resetSession();
        $harness->server(Harness::resetOk($reset));
        self::assertFalse($harness->core->isSessionDirty());
    }

    public function testRoutesOpenAtTheMqlOkAndCloseHereWithoutAnError(): void
    {
        $harness = new Harness();
        $harness->connected();
        $subscribe = $harness->execute('SUBSCRIBE TO [Shop].[Orders]');
        $events = $harness->server(
            Harness::mqlOk($subscribe, state: SessionState::SUBSCRIPTIONS, subscriptionId: '1'),
            Harness::changeNotification('1'),
            Harness::changeNotification('2'),
        );
        self::assertCount(2, $events);
        self::assertInstanceOf(MqlOk::class, $events[0]);
        self::assertSame(['1' => SubscriptionKind::Change], $harness->core->subscriptions());
        $pending = $harness->execute();
        $harness->written();
        $closed = $harness->core->close();
        self::assertEquals(new RouteClosed('1', null), $closed[0]);
        self::assertInstanceOf(RequestFailed::class, $closed[1]);
        self::assertSame($pending, $closed[1]->requestId);
        self::assertInstanceOf(ConnectionClosedException::class, $closed[1]->error);
        self::assertEquals(new ConnectionClosed(null), $closed[2]);
        self::assertSame([], $harness->core->close());
    }

    public function testAReleasedSubscriptionsPushesAreIgnored(): void
    {
        $harness = new Harness();
        $harness->connected();
        $subscribe = $harness->execute('SUBSCRIBE TO PLUGIN [p] CHANNEL \'c\'');
        $harness->server(Harness::mqlOk($subscribe, subscriptionId: 'sub_1', subscriptionKind: 3));
        self::assertTrue($harness->core->releaseSubscription('sub_1'));
        self::assertFalse($harness->core->releaseSubscription('sub_1'));
        self::assertSame([], $harness->server(Harness::pluginNotification('sub_1')));
    }

    public function testATerminatedSessionRefusesEveryLaterRequestWithItsNotice(): void
    {
        $harness = new Harness();
        $harness->connected();
        $harness->server(Harness::sessionTerminated());
        self::assertSame(ConnectionState::Terminated, $harness->core->state());
        try {
            $harness->execute();
            self::fail('A terminated session queued a request.');
        } catch (SessionTerminatedException $error) {
            self::assertSame(ErrorClass::Cancellation, $error->errorClass);
            self::assertSame('SESSION_TERMINATED', $error->errorCode);
        }
        self::assertEquals([new ConnectionClosed(null)], $harness->core->receiveEof());
    }

    /**
     * @return array<string, array{string}>
     */
    public static function afterTheNotice(): array
    {
        return [
            "the stream's end" => ['eof'],
            "the client's close" => ['close'],
            'a transport failure' => ['lost'],
            'a further frame' => ['frame'],
        ];
    }

    /**
     * The notice fails every later request whatever came after it, as session termination says.
     */
    #[DataProvider('afterTheNotice')]
    public function testATerminatedSessionRefusesEveryLaterRequestWithItsNoticeWhateverFollowedIt(string $then): void
    {
        $harness = new Harness();
        $harness->connected();
        $harness->server(Harness::sessionTerminated());
        match ($then) {
            'eof' => $harness->eof(),
            'close' => $harness->core->close(),
            'lost' => $harness->core->connectionLost(new \RuntimeException('The connection was reset.')),
            default => $harness->server(Harness::pong('x')),
        };
        try {
            $harness->execute();
            self::fail('A terminated session queued a request.');
        } catch (SessionTerminatedException $error) {
            self::assertSame(['Cancellation/SESSION_TERMINATED', 'SESSION_TERMINATED'], ErrorType::of($error));
        }
    }

    public function testPingsMayPrecedeAConnectAndPongsEchoTheirFirst64Bytes(): void
    {
        $harness = new Harness();
        $harness->core->ping(str_repeat('p', 100));
        $events = $harness->server(Harness::pong(str_repeat('p', 64)));
        self::assertEquals([new Pong(str_repeat('p', 64))], $events);
    }

    public function testATotalCountArrivesOnlyWhenAskedFor(): void
    {
        $harness = new Harness();
        $harness->connected();
        $request = $harness->core->execute('FROM [Kit].[Scalars]', [], new RequestOptions(includeTotalCount: true));
        $events = $harness->server(
            Harness::resultSchema($request, Harness::INT32_ID_SCHEMA),
            Harness::row($request, Harness::int32Row(7)),
            Harness::resultEnd($request, total: 1),
        );
        $end = $events[2];
        self::assertInstanceOf(ResultEnd::class, $end);
        self::assertSame(1, $end->totalCount);
    }

    public function testTheIdentifiersRunOutAtTheirLast(): void
    {
        $core = new ClientProtocol();
        $next = new \ReflectionProperty(ClientProtocol::class, 'nextId');
        $next->setValue($core, ClientProtocol::MAX_REQUEST_ID);
        self::assertSame(ClientProtocol::MAX_REQUEST_ID, $core->connect('shop', 'app', 's3cret'));
        self::assertTrue($core->isExhausted());
        $this->expectException(InvalidOperationException::class);
        $core->resetSession();
    }
}
