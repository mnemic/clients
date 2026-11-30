<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Tests\Support\Otel;

use OpenTelemetry\API\Trace\SpanBuilderInterface;
use OpenTelemetry\API\Trace\SpanContextInterface;
use OpenTelemetry\API\Trace\SpanInterface;
use OpenTelemetry\Context\ContextInterface;

final class RecordingSpanBuilder implements SpanBuilderInterface
{
    private int $kind = 0;
    /** @var array<string, mixed> */
    private array $attributes = [];

    public function __construct(
        private readonly RecordingTracerProvider $provider,
        private readonly string $name,
    ) {}

    public function setParent(ContextInterface|false|null $context): SpanBuilderInterface
    {
        return $this;
    }

    /**
     * @param iterable<mixed, mixed> $attributes
     */
    public function addLink(SpanContextInterface $context, iterable $attributes = []): SpanBuilderInterface
    {
        return $this;
    }

    public function setAttribute(string $key, mixed $value): SpanBuilderInterface
    {
        $this->attributes[$key] = $value;
        return $this;
    }

    /**
     * @param iterable<mixed, mixed> $attributes
     */
    public function setAttributes(iterable $attributes): SpanBuilderInterface
    {
        foreach ($attributes as $key => $value) {
            $this->attributes[\is_int($key) || \is_string($key) ? (string) $key : ''] = $value;
        }
        return $this;
    }

    public function setStartTimestamp(int $timestampNanos): SpanBuilderInterface
    {
        return $this;
    }

    public function setSpanKind(int $spanKind): SpanBuilderInterface
    {
        $this->kind = $spanKind;
        return $this;
    }

    public function startSpan(): SpanInterface
    {
        $span = new RecordingSpan($this->name, $this->kind, $this->attributes);
        $this->provider->spans[] = $span;
        return $span;
    }
}
