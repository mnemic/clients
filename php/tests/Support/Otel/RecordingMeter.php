<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Tests\Support\Otel;

use OpenTelemetry\API\Metrics\AsynchronousInstrument;
use OpenTelemetry\API\Metrics\CounterInterface;
use OpenTelemetry\API\Metrics\GaugeInterface;
use OpenTelemetry\API\Metrics\HistogramInterface;
use OpenTelemetry\API\Metrics\MeterInterface;
use OpenTelemetry\API\Metrics\MeterProviderInterface;
use OpenTelemetry\API\Metrics\Noop\NoopMeter;
use OpenTelemetry\API\Metrics\ObservableCallbackInterface;
use OpenTelemetry\API\Metrics\ObservableCounterInterface;
use OpenTelemetry\API\Metrics\ObservableGaugeInterface;
use OpenTelemetry\API\Metrics\ObservableUpDownCounterInterface;
use OpenTelemetry\API\Metrics\UpDownCounterInterface;

/**
 * A meter provider of the OpenTelemetry API that is its own one meter: it records the measurements of its histograms
 * and counters by instrument name, each instrument's unit and advice, and the meters asked for, and holds the
 * callbacks of its observable up-down counters, which `RecordingObservable::collect` runs.
 */
final class RecordingMeter implements MeterProviderInterface, MeterInterface
{
    /** @var list<array{string, ?string, ?string}> */
    public array $meters = [];
    /** @var array<string, list<array{float|int, array<array-key, mixed>}>> */
    public array $measurements = [];
    /** @var array<string, array{?string, array<array-key, mixed>}> */
    public array $instruments = [];
    /** @var array<string, RecordingObservable> */
    public array $observables = [];

    /**
     * @param iterable<mixed, mixed> $attributes
     */
    public function getMeter(string $name, ?string $version = null, ?string $schemaUrl = null, iterable $attributes = []): MeterInterface
    {
        $this->meters[] = [$name, $version, $schemaUrl];
        return $this;
    }

    public function batchObserve(callable $callback, AsynchronousInstrument $instrument, AsynchronousInstrument ...$instruments): ObservableCallbackInterface
    {
        return (new NoopMeter())->batchObserve($callback, $instrument, ...$instruments);
    }

    /**
     * @param array<array-key, mixed> $advisory
     */
    public function createCounter(string $name, ?string $unit = null, ?string $description = null, array $advisory = []): CounterInterface
    {
        $this->instruments[$name] = [$unit, $advisory];
        return new RecordingInstrument($this, $name);
    }

    /**
     * @param array<array-key, mixed>|callable $advisory
     */
    public function createObservableCounter(string $name, ?string $unit = null, ?string $description = null, array|callable $advisory = [], callable ...$callbacks): ObservableCounterInterface
    {
        return (new NoopMeter())->createObservableCounter($name);
    }

    /**
     * @param array<array-key, mixed> $advisory
     */
    public function createHistogram(string $name, ?string $unit = null, ?string $description = null, array $advisory = []): HistogramInterface
    {
        $this->instruments[$name] = [$unit, $advisory];
        return new RecordingInstrument($this, $name);
    }

    /**
     * @param array<array-key, mixed> $advisory
     */
    public function createGauge(string $name, ?string $unit = null, ?string $description = null, array $advisory = []): GaugeInterface
    {
        return (new NoopMeter())->createGauge($name);
    }

    /**
     * @param array<array-key, mixed>|callable $advisory
     */
    public function createObservableGauge(string $name, ?string $unit = null, ?string $description = null, array|callable $advisory = [], callable ...$callbacks): ObservableGaugeInterface
    {
        return (new NoopMeter())->createObservableGauge($name);
    }

    /**
     * @param array<array-key, mixed> $advisory
     */
    public function createUpDownCounter(string $name, ?string $unit = null, ?string $description = null, array $advisory = []): UpDownCounterInterface
    {
        return (new NoopMeter())->createUpDownCounter($name);
    }

    /**
     * @param array<array-key, mixed>|callable $advisory
     */
    public function createObservableUpDownCounter(string $name, ?string $unit = null, ?string $description = null, array|callable $advisory = [], callable ...$callbacks): ObservableUpDownCounterInterface
    {
        $this->instruments[$name] = [$unit, []];
        return $this->observables[$name] = new RecordingObservable();
    }

    /**
     * @param iterable<mixed, mixed> $attributes
     */
    public function record(string $name, float|int $amount, iterable $attributes): void
    {
        $this->measurements[$name][] = [$amount, \is_array($attributes) ? $attributes : iterator_to_array($attributes)];
    }
}
