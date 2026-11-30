<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Tests\Support\Otel;

use OpenTelemetry\API\Metrics\CounterInterface;
use OpenTelemetry\API\Metrics\HistogramInterface;
use OpenTelemetry\Context\ContextInterface;

/**
 * A histogram or counter whose measurements its meter records.
 */
final class RecordingInstrument implements HistogramInterface, CounterInterface
{
    public function __construct(
        private readonly RecordingMeter $meter,
        private readonly string $name,
    ) {}

    /**
     * @param iterable<mixed, mixed> $attributes
     */
    public function record(float|int $amount, iterable $attributes = [], ContextInterface|false|null $context = null): void
    {
        $this->meter->record($this->name, $amount, $attributes);
    }

    /**
     * @param iterable<mixed, mixed> $attributes
     */
    public function add(float|int $amount, iterable $attributes = [], ContextInterface|false|null $context = null): void
    {
        $this->meter->record($this->name, $amount, $attributes);
    }

    public function isEnabled(): bool
    {
        return true;
    }
}
