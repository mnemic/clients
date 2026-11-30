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
    /** @var array<string, string|int> */
    private readonly array $attributes;
    /** @var list<ObservableCallbackInterface> */
    private array $callbacks = [];
    private readonly HistogramInterface $createTime;
    private readonly HistogramInterface $waitTime;
    private readonly HistogramInterface $useTime;
    private readonly CounterInterface $timeouts;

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

    public function close(): void
    {
        foreach ($this->callbacks as $callback) {
            $callback->detach();
        }
        $this->callbacks = [];
    }
}
