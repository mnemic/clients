<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Tests\Support;

use Mnemic\Connection;
use Mnemic\ConnectionOptions;
use Mnemic\Pool;
use Mnemic\PoolOptions;
use Mnemic\SessionParameter;
use Mnemic\StatementAnswer;
use Mnemic\Telemetry\Telemetry;
use PHPUnit\Framework\TestCase;

/**
 * A test against an in-process `Engine`, its clients waiting through an `EngineWaiter` that runs it.
 */
abstract class EngineTestCase extends TestCase
{
    private static ?Engine $shared = null;
    protected Engine $engine;
    protected EngineWaiter $waiter;

    protected function setUp(): void
    {
        self::$shared ??= new Engine();
        $this->engine = self::$shared;
        $this->engine->reset();
        $this->waiter = new EngineWaiter($this->engine);
    }

    protected function tearDown(): void
    {
        $this->engine->reset();
    }

    /**
     * Options for the engine's connections: the engine's waiter, no heartbeat unless asked, and short bounds.
     *
     * @param list<SessionParameter>           $sessionParameters
     * @param ?\Closure(StatementAnswer): void $onStatementAnswered
     */
    protected function options(
        float $heartbeatInterval = 0.0,
        float $cancelGrace = 1.0,
        int $cancelledRowBytes = ConnectionOptions::DEFAULT_CANCELLED_ROW_BYTES,
        int $subscriptionBuffer = ConnectionOptions::DEFAULT_SUBSCRIPTION_BUFFER,
        float $connectAnswerTimeout = 5.0,
        ?Telemetry $telemetry = null,
        array $sessionParameters = [],
        ?\Closure $onStatementAnswered = null,
        bool $reportUnknownCommitOutcomes = false,
    ): ConnectionOptions {
        return new ConnectionOptions(
            heartbeatInterval: $heartbeatInterval,
            cancelGrace: $cancelGrace,
            cancelledRowBytes: $cancelledRowBytes,
            subscriptionBuffer: $subscriptionBuffer,
            connectAnswerTimeout: $connectAnswerTimeout,
            waiter: $this->waiter,
            telemetry: $telemetry,
            sessionParameters: $sessionParameters,
            onStatementAnswered: $onStatementAnswered,
            reportUnknownCommitOutcomes: $reportUnknownCommitOutcomes,
        );
    }

    protected function connect(?ConnectionOptions $options = null): Connection
    {
        return Connection::connect($this->engine->url(), $options ?? $this->options());
    }

    protected function pool(?PoolOptions $options = null): Pool
    {
        return new Pool($this->engine->url(), $options ?? new PoolOptions($this->options()));
    }
}
