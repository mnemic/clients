<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Telemetry;

use Mnemic\PoolStats;
use OpenTelemetry\API\Metrics\CounterInterface;
use OpenTelemetry\API\Metrics\HistogramInterface;
use OpenTelemetry\API\Metrics\MeterInterface;
use OpenTelemetry\API\Metrics\ObservableCallbackInterface;
use OpenTelemetry\API\Metrics\ObserverInterface;

/**
 * One pool's `db.client.connection.*` metrics, each with `db.client.connection.pool.name`, `db.system.name` and the
 * `db.namespace`, `server.address` and `server.port` of its connections: the connections by state, the limit and the
 * pending acquires, observed from the pool's statistics, and the timeouts and the create, wait and use times. A
 * connection being opened counts in neither state; one leased, probed for a lease or being reset on its return counts
 * as used.
 *
 * @internal
 */
final class OpenTelemetryPool implements PoolTelemetry
{
    /** What each metric of a pool's servers carries: a group's servers come and go, and each address would be a series of its own. */
    private const array SYSTEM = ['db.system.name' => 'mnemic'];

    /** @var array<string, string|int> */
    private readonly array $attributes;
    /** @var list<ObservableCallbackInterface> */
    private array $callbacks = [];
    private readonly HistogramInterface $createTime;
    private readonly HistogramInterface $waitTime;
    private readonly HistogramInterface $useTime;
    private readonly CounterInterface $timeouts;
    private readonly HistogramInterface $choiceTime;
    private readonly CounterInterface $moves;
    private readonly CounterInterface $changes;
    private readonly CounterInterface $unknown;

    /**
     * @param \Closure(): PoolStats $stats
     */
    public function __construct(MeterInterface $meter, PoolInfo $pool, \Closure $stats)
    {
        $attributes = [
            'db.client.connection.pool.name' => $pool->name,
            'db.system.name' => 'mnemic',
            'server.address' => $pool->address,
            'server.port' => $pool->port,
        ];
        if ($pool->namespace !== null) {
            $attributes['db.namespace'] = $pool->namespace;
        }
        $this->attributes = $attributes;
        $count = $meter->createObservableUpDownCounter('db.client.connection.count', '{connection}', 'The number of connections that are currently in the state described by the state attribute.');
        $limit = $meter->createObservableUpDownCounter('db.client.connection.limit', '{connection}', 'The maximum number of open connections allowed.');
        $pending = $meter->createObservableUpDownCounter('db.client.connection.pending_requests', '{request}', 'The number of current pending requests for an open connection.');
        $this->callbacks[] = $count->observe(static function (ObserverInterface $observer) use ($stats, $attributes): void {
            $now = $stats();
            $observer->observe($now->idle, $attributes + ['db.client.connection.state' => 'idle']);
            $observer->observe($now->leased + $now->returning, $attributes + ['db.client.connection.state' => 'used']);
        });
        $this->callbacks[] = $limit->observe(static function (ObserverInterface $observer) use ($stats, $attributes): void {
            $observer->observe($stats()->maxConnections, $attributes);
        });
        $this->callbacks[] = $pending->observe(static function (ObserverInterface $observer) use ($stats, $attributes): void {
            $observer->observe($stats()->pending, $attributes);
        });
        $advice = ['ExplicitBucketBoundaries' => OpenTelemetry::DURATION_BUCKETS];
        $this->createTime = $meter->createHistogram('db.client.connection.create_time', 's', 'The time it took to create a new connection.', $advice);
        $this->waitTime = $meter->createHistogram('db.client.connection.wait_time', 's', 'The time it took to obtain an open connection from the pool.', $advice);
        $this->useTime = $meter->createHistogram('db.client.connection.use_time', 's', 'The time between borrowing a connection and returning it to the pool.', $advice);
        $this->timeouts = $meter->createCounter('db.client.connection.timeouts', '{timeout}', 'The number of connection timeouts that have occurred trying to obtain a connection from the pool.');
        $this->choiceTime = $meter->createHistogram('mnemic.client.server.wait_time', 's', 'The time a call waited until a server fitted it.', $advice);
        $this->moves = $meter->createCounter('mnemic.client.server.moves', '{move}', 'The number of times a call went on at another server than its attempt before.');
        $this->changes = $meter->createCounter('mnemic.client.server.writable_changes', '{change}', 'The number of times a pool saw another server take over the writes.');
        $this->unknown = $meter->createCounter('mnemic.client.unknown_outcomes', '{call}', 'The number of calls that failed without anybody knowing whether their work took effect.');
    }

    public function created(float $seconds): void
    {
        $this->createTime->record($seconds, $this->attributes);
    }

    public function waited(float $seconds): void
    {
        $this->waitTime->record($seconds, $this->attributes);
    }

    public function used(float $seconds): void
    {
        $this->useTime->record($seconds, $this->attributes);
    }

    public function timedOut(): void
    {
        $this->timeouts->add(1, $this->attributes);
    }

    public function choseServer(float $seconds, bool $reads, bool $found): void
    {
        $this->choiceTime->record($seconds, self::SYSTEM + ['mnemic.client.access' => $reads ? 'read' : 'write'] + ($found ? [] : ['error.type' => 'NoServer']));
    }

    public function movedServer(): void
    {
        $this->moves->add(1, self::SYSTEM);
    }

    public function changedWritable(): void
    {
        $this->changes->add(1, self::SYSTEM);
    }

    public function outcomeUnknown(): void
    {
        $this->unknown->add(1, self::SYSTEM);
    }

    public function close(): void
    {
        foreach ($this->callbacks as $callback) {
            $callback->detach();
        }
        $this->callbacks = [];
    }
}
