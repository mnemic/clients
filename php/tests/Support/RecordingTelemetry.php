<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Tests\Support;

use Mnemic\PoolStats;
use Mnemic\Telemetry\ErrorType;
use Mnemic\Telemetry\Operation;
use Mnemic\Telemetry\PoolInfo;
use Mnemic\Telemetry\PoolTelemetry;
use Mnemic\Telemetry\Telemetry;

/**
 * A telemetry that records each operation as it ends, with the `error.type` and status code of its failure, and each
 * pool's measurements by name.
 */
final class RecordingTelemetry implements Telemetry, PoolTelemetry
{
    /** @var list<array{Operation, ?string, ?string}> */
    public array $ended = [];
    public int $started = 0;
    /** @var list<string> */
    public array $pool = [];
    /** @var list<string> what the pool measured of several servers */
    public array $servers = [];
    public ?PoolInfo $info = null;
    /** @var ?\Closure(): PoolStats */
    public ?\Closure $stats = null;

    public function startOperation(Operation $operation): \Closure
    {
        $this->started++;
        return function (?\Throwable $error) use ($operation): void {
            [$type, $code] = $error === null ? [null, null] : ErrorType::of($error);
            $this->ended[] = [$operation, $type, $code];
        };
    }

    public function pool(PoolInfo $pool, \Closure $stats): PoolTelemetry
    {
        $this->info = $pool;
        $this->stats = $stats;
        return $this;
    }

    /**
     * Each ended operation's name and `error.type`, `ok` for success.
     *
     * @return list<string>
     */
    public function summary(): array
    {
        return array_map(static fn(array $ended): string => ($ended[0]->name ?? '(none)') . ' ' . ($ended[1] ?? 'ok'), $this->ended);
    }

    public function created(float $seconds): void
    {
        $this->pool[] = 'created';
    }

    public function waited(float $seconds): void
    {
        $this->pool[] = 'waited';
    }

    public function used(float $seconds): void
    {
        $this->pool[] = 'used';
    }

    public function timedOut(): void
    {
        $this->pool[] = 'timed out';
    }

    public function choseServer(float $seconds, bool $reads, bool $found): void
    {
        $this->servers[] = ($reads ? 'read' : 'write') . ($found ? ' found' : ' found none');
    }

    public function movedServer(): void
    {
        $this->servers[] = 'moved';
    }

    public function changedWritable(): void
    {
        $this->servers[] = 'writable changed';
    }

    public function outcomeUnknown(): void
    {
        $this->servers[] = 'outcome unknown';
    }

    public function close(): void
    {
        $this->pool[] = 'closed';
    }
}
