<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Tests\Unit;

use Mnemic\Exception\ConnectionLostException;
use Mnemic\Exception\UserException;
use Mnemic\Exception\ValueException;
use Mnemic\PoolOptions;
use Mnemic\Protocol\ChangeNotification;
use Mnemic\Protocol\PluginNotification;
use Mnemic\Protocol\SubscriptionKind;
use Mnemic\Tests\Support\EngineTestCase;
use Mnemic\Tests\Support\Harness;

/**
 * Subscriptions by the conventions: notifications in the order they arrived, the three ends and what each leaves to
 * read, the bound on unread notifications that stops the connection reading unless a request awaits its answer, and
 * the refusal of any statement that is no SUBSCRIBE.
 */
final class SubscriptionTest extends EngineTestCase
{
    public function testNotificationsArriveInOrderAndTheServersEndFollowsThem(): void
    {
        $connection = $this->connect();
        $subscription = $connection->subscribe('SUBSCRIBE TO [Shop].[Orders]');
        self::assertSame('sub_1', $subscription->id());
        self::assertSame(SubscriptionKind::Change, $subscription->kind());
        $this->engine->push(Harness::changeNotification('sub_1', 1) . Harness::changeNotification('sub_1', 2) . Harness::subscriptionEnded('sub_1'));
        $keys = new \ArrayObject();
        try {
            foreach ($subscription as $notification) {
                self::assertInstanceOf(ChangeNotification::class, $notification);
                $keys[] = $notification->key;
            }
            self::fail('A subscription the server ended ended quietly.');
        } catch (UserException $error) {
            self::assertSame('COLLECTION_NOT_FOUND', $error->errorCode);
        }
        self::assertSame([1, 2], $keys->getArrayCopy());
        self::assertTrue($subscription->isEnded());
    }

    public function testATimeoutLeavesTheSubscriptionOpen(): void
    {
        $connection = $this->connect();
        $subscription = $connection->subscribe('subscribe to plugin [Audit] channel [events]');
        self::assertSame(SubscriptionKind::Plugin, $subscription->kind());
        self::assertNull($subscription->next(0.1));
        $this->engine->push(Harness::pluginNotification('sub_1', 'payload'));
        $notification = $subscription->next(1.0);
        self::assertInstanceOf(PluginNotification::class, $notification);
        self::assertSame('payload', $notification->payload);
        self::assertFalse($subscription->isEnded());
    }

    public function testClosingEndsItQuietlyWithUnsubscribeAndDropsWhatWasUnread(): void
    {
        $connection = $this->connect();
        $subscription = $connection->subscribe('SUBSCRIBE TO [Shop].[Orders]');
        $this->engine->push(Harness::changeNotification('sub_1'));
        self::assertGreaterThan(0.0, $connection->ping(1.0));
        $subscription->close();
        self::assertTrue($subscription->isEnded());
        self::assertNull($subscription->next(0.05));
        self::assertNull($subscription->error());
        self::assertSame('UNSUBSCRIBE @id', $this->engine->texts[1]);
    }

    public function testTheConnectionsFailureFollowsTheNotificationsBeforeIt(): void
    {
        $connection = $this->connect();
        $subscription = $connection->subscribe('SUBSCRIBE TO [Shop].[Orders]');
        $this->engine->push(Harness::changeNotification('sub_1', 5));
        $this->engine->connections[0]->close();
        $notification = $subscription->next(1.0);
        self::assertInstanceOf(ChangeNotification::class, $notification);
        $this->expectException(ConnectionLostException::class);
        $subscription->next(1.0);
    }

    public function testAResetEndsItQuietly(): void
    {
        $connection = $this->connect();
        $subscription = $connection->subscribe('SUBSCRIBE TO [Shop].[Orders]');
        $connection->reset(1.0);
        self::assertTrue($subscription->isEnded());
        self::assertNull($subscription->error());
    }

    public function testAStatementThatIsNoSubscribeIsRefusedBeforeItIsSent(): void
    {
        $connection = $this->connect();
        foreach (["\u{00A0}SUBSCRIBE TO [Shop].[Orders]", 'SUBSCRIBE1 TO [Shop].[Orders]', 'UNSUBSCRIBE @id', 'FROM [Shop].[Orders]'] as $text) {
            try {
                $connection->subscribe($text);
                self::fail(\sprintf('"%s" was sent as a subscription.', $text));
            } catch (ValueException) {
                self::assertSame([], $this->engine->texts);
            }
        }
        self::assertSame('sub_1', $connection->subscribe("-- a comment\n/* and /* nested */ */ subscribe TO [Shop].[Orders]")->id());
    }

    public function testAFullBufferStopsTheReadsUnlessARequestAwaitsItsAnswer(): void
    {
        $connection = $this->connect($this->options(subscriptionBuffer: 2));
        $full = $connection->subscribe('SUBSCRIBE TO [Shop].[Orders]');
        $other = $connection->subscribe('SUBSCRIBE TO [Shop].[Products]');
        $this->engine->push(Harness::changeNotification('sub_1', 1) . Harness::changeNotification('sub_1', 2) . Harness::changeNotification('sub_1', 3));
        self::assertNull($other->next(0.1));
        // sub_1 holds its bound unread, so the connection reads no further while nothing awaits an answer.
        $this->engine->push(Harness::changeNotification('sub_2', 9));
        self::assertNull($other->next(0.2));
        // A request awaiting its answer reads on past the bound.
        self::assertSame(1, $connection->execute('INSERT')->affectedCount);
        $notification = $other->next(0.0);
        self::assertInstanceOf(ChangeNotification::class, $notification);
        self::assertSame(9, $notification->key);
        foreach ([1, 2, 3] as $key) {
            $next = $full->next(1.0);
            self::assertInstanceOf(ChangeNotification::class, $next);
            self::assertSame($key, $next->key);
        }
    }

    public function testAPoolsSubscriptionHoldsItsLeaseUntilItEnds(): void
    {
        $pool = $this->pool(new PoolOptions($this->options()));
        $subscription = $pool->subscribe('SUBSCRIBE TO [Shop].[Orders]');
        self::assertSame(1, $pool->stats()->leased);
        $subscription->close();
        self::assertSame([0, 1], [$pool->stats()->leased, $pool->stats()->returning]);
        // The pool reads the reset written as the lease came back before it leases the connection again.
        self::assertSame(1, $pool->execute('INSERT')->affectedCount);
        self::assertSame(1, $this->engine->resets);
        self::assertSame([1, 0], [$pool->stats()->idle, $pool->stats()->returning]);
        $pool->close();
    }
}
