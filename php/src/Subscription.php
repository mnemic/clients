<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic;

use Mnemic\Exception\MnemicException;
use Mnemic\Exception\ServerException;
use Mnemic\Internal\Link;
use Mnemic\Protocol\ChangeNotification;
use Mnemic\Protocol\PluginNotification;
use Mnemic\Protocol\SubscriptionKind;

/**
 * One subscription's notifications, in the order the server sent them, read by `next` with a timeout or by iterating,
 * which waits until the subscription ends.
 *
 * It ends one of three ways. The application ends it, by `close`, a reset, closing the connection or giving back the
 * lease that holds it: it ends without an error, and notifications not read yet are dropped. The server ends it with
 * SubscriptionEnded: the notifications that arrived before are read, and then its `UserException`. The connection
 * fails or its session is terminated: the notifications that arrived before are read, and then the failure. Nothing
 * subscribes again on its own. Notifications wait unread up to the connection's subscription buffer, and then the
 * connection stops reading until the application reads, unless a request on it awaits its answer.
 *
 * @implements \IteratorAggregate<int, ChangeNotification|PluginNotification>
 */
final class Subscription implements \IteratorAggregate
{
    private const int OPEN = 0;
    private const int STOPPING = 1;
    private const int ENDED = 2;

    /** @var \SplQueue<ChangeNotification|PluginNotification> */
    private readonly \SplQueue $queue;
    private int $state = self::OPEN;
    private ?MnemicException $error = null;
    /** @var list<\Closure(): void> */
    private array $ended = [];
    /** @var ?\Closure(string, array<string, mixed>, float): Outcome how `close` runs its UNSUBSCRIBE */
    private ?\Closure $execute = null;
    /** @var ?\Closure(string, array<string, mixed>): void how a loop left early writes its UNSUBSCRIBE, reading nothing */
    private ?\Closure $unsubscribe = null;
    /** Whether giving back the lease the subscription holds ends it, whose reset ends it on the server too. */
    private bool $endsWithLease = false;

    /** @internal */
    public function __construct(
        private readonly Link $link,
        private readonly string $id,
        private readonly SubscriptionKind $kind,
    ) {
        $this->queue = new \SplQueue();
    }

    /** The identifier the server named the subscription by, which `UNSUBSCRIBE` names. */
    public function id(): string
    {
        return $this->id;
    }

    /** Which pushes the subscription receives, as its MqlOk named it. */
    public function kind(): SubscriptionKind
    {
        return $this->kind;
    }

    /**
     * Whether the subscription ended, whichever way.
     */
    public function isEnded(): bool
    {
        return $this->state === self::ENDED;
    }

    /** The server's error or the connection's failure that ended the subscription; null while it lives or when the application ended it. */
    public function error(): ?MnemicException
    {
        return $this->error;
    }

    /**
     * The next notification, waiting for it up to `$timeout` seconds, or for ever without one; null when the timeout
     * passes or the handle is cancelled first, which leaves the subscription open, and once the application ended it.
     * After the notifications that arrived before it, the server's error or the connection's failure that ended it is
     * thrown.
     *
     * @throws MnemicException
     */
    public function next(?float $timeout = null, ?CancelHandle $cancel = null): ChangeNotification|PluginNotification|null
    {
        $deadline = $timeout === null ? null : $this->link->waiter->now() + max(0.0, $timeout);
        while (true) {
            if (!$this->queue->isEmpty()) {
                $full = $this->queue->count() >= $this->link->options->subscriptionBuffer;
                $notification = $this->queue->dequeue();
                if ($full) {
                    // Room below the bound lets a fiber that runs the connection with its reads paused read on.
                    $this->link->readsMayResume();
                }
                return $notification;
            }
            if ($this->isEnded()) {
                if ($this->error !== null) {
                    throw $this->error;
                }
                return null;
            }
            $arrived = $this->link->await(fn(): bool => !$this->queue->isEmpty() || $this->state === self::ENDED, $deadline, $cancel);
            if (!$arrived) {
                return null;
            }
        }
    }

    /**
     * Every notification until the subscription ends, then the server's error or the connection's failure if one
     * ended it. Leaving the loop early ends the subscription, writing its UNSUBSCRIBE and reading nothing.
     *
     * @return \Generator<int, ChangeNotification|PluginNotification>
     */
    public function getIterator(): \Generator
    {
        $complete = false;
        try {
            while (($notification = $this->next()) !== null) {
                yield $notification;
            }
            $complete = true;
        } finally {
            if (!$complete && $this->state !== self::ENDED) {
                $this->leave();
            }
        }
    }

    /**
     * End the subscription from a loop left early, reading nothing, since PHP 8.3 corrupts what it decodes in a
     * generator's cleanup that a destructor runs: delivery stops at once, notifications not read are dropped, and its
     * UNSUBSCRIBE is written, whose answer whatever runs the connection next reads, one that fails closing the
     * connection; a pool's subscription writes none, since giving its lease back resets the session.
     */
    private function leave(): void
    {
        $this->state = self::STOPPING;
        while (!$this->queue->isEmpty()) {
            $this->queue->dequeue();
        }
        if (!$this->endsWithLease && $this->unsubscribe !== null && $this->link->isOpen()) {
            ($this->unsubscribe)('UNSUBSCRIBE @id', ['id' => $this->id]);
        }
        $this->link->release($this);
        $this->end(null);
    }

    /**
     * End the subscription with `UNSUBSCRIBE`: delivery stops at once, notifications not read are dropped, and the
     * call returns once the server answered, within `$timeout` seconds, the cancellation grace by default. One that
     * fails can be called again; closing a subscription that ended sends nothing.
     *
     * @throws MnemicException
     */
    public function close(?float $timeout = null): void
    {
        if ($this->state === self::ENDED) {
            return;
        }
        $this->state = self::STOPPING;
        while (!$this->queue->isEmpty()) {
            $this->queue->dequeue();
        }
        $execute = $this->execute;
        if ($execute !== null && $this->link->isOpen()) {
            try {
                $execute('UNSUBSCRIBE @id', ['id' => $this->id], $timeout ?? $this->link->options->cancelGrace);
            } catch (ServerException $error) {
                // One the server already released is over, as is one whose session or connection ended meanwhile.
                if ($error->errorCode !== 'UNKNOWN_OBJECT' && !$this->isEnded()) {
                    throw $error;
                }
            } catch (MnemicException $error) {
                if (!$this->isEnded() && $this->link->isOpen()) {
                    throw $error;
                }
            }
        }
        $this->link->release($this);
        $this->end(null);
    }

    /**
     * @internal
     *
     * @param \Closure(string, array<string, mixed>, float): Outcome $execute
     * @param \Closure(string, array<string, mixed>): void           $unsubscribe
     */
    public function attach(\Closure $execute, \Closure $unsubscribe): void
    {
        $this->execute = $execute;
        $this->unsubscribe = $unsubscribe;
    }

    /**
     * The subscription ends as the lease it holds is given back, whose reset ends it on the server too.
     *
     * @internal
     */
    public function endWithLease(): void
    {
        $this->endsWithLease = true;
    }

    /** @internal */
    public function unread(): int
    {
        return $this->queue->count();
    }

    /** @internal */
    public function deliver(ChangeNotification|PluginNotification $notification): void
    {
        if ($this->state === self::OPEN) {
            $this->queue->enqueue($notification);
        }
    }

    /**
     * End the subscription: quietly, dropping what is unread, when `$error` is null or the application was ending it;
     * after the unread notifications with `$error` otherwise.
     *
     * @internal
     */
    public function end(?MnemicException $error): void
    {
        if ($this->state === self::ENDED) {
            return;
        }
        if ($error === null || $this->state === self::STOPPING) {
            while (!$this->queue->isEmpty()) {
                $this->queue->dequeue();
            }
        } else {
            $this->error = $error;
        }
        $this->state = self::ENDED;
        $hooks = $this->ended;
        $this->ended = [];
        foreach ($hooks as $hook) {
            $this->link->afterwards($hook);
        }
    }

    /**
     * Run `$hook` once the subscription ended, once no fiber runs its connection.
     *
     * @internal
     *
     * @param \Closure(): void $hook
     */
    public function whenEnded(\Closure $hook): void
    {
        if ($this->state === self::ENDED) {
            $this->link->afterwards($hook);
            return;
        }
        $this->ended[] = $hook;
    }
}
