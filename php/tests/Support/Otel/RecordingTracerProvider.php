<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Tests\Support\Otel;

use OpenTelemetry\API\Trace\SpanBuilderInterface;
use OpenTelemetry\API\Trace\TracerInterface;
use OpenTelemetry\API\Trace\TracerProviderInterface;

/**
 * A tracer provider of the OpenTelemetry API that records the tracers asked for and every span they start; it is its
 * own tracer.
 */
final class RecordingTracerProvider implements TracerProviderInterface, TracerInterface
{
    /** @var list<array{string, ?string, ?string}> */
    public array $tracers = [];
    /** @var list<RecordingSpan> */
    public array $spans = [];

    /**
     * @param iterable<mixed, mixed> $attributes
     */
    public function getTracer(string $name, ?string $version = null, ?string $schemaUrl = null, iterable $attributes = []): TracerInterface
    {
        $this->tracers[] = [$name, $version, $schemaUrl];
        return $this;
    }

    public function spanBuilder(string $spanName): SpanBuilderInterface
    {
        return new RecordingSpanBuilder($this, $spanName);
    }

    public function isEnabled(): bool
    {
        return true;
    }
}
