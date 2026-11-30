<?php

// SPDX-License-Identifier: Apache-2.0

declare(strict_types=1);

namespace Mnemic\Tests\Support\Otel;

use OpenTelemetry\API\Trace\Span;
use OpenTelemetry\API\Trace\SpanContext;
use OpenTelemetry\API\Trace\SpanContextInterface;
use OpenTelemetry\API\Trace\SpanInterface;

final class RecordingSpan extends Span
{
    public ?string $status = null;
    public ?string $description = null;
    public bool $ended = false;

    /**
     * @param array<string, mixed> $attributes
     */
    public function __construct(
        public string $name,
        public readonly int $kind,
        public array $attributes,
    ) {}

    public function getContext(): SpanContextInterface
    {
        return SpanContext::getInvalid();
    }

    public function isRecording(): bool
    {
        return !$this->ended;
    }

    /**
     * @param bool|int|float|string|array<array-key, mixed>|null $value
     */
    public function setAttribute(string $key, bool|int|float|string|array|null $value): SpanInterface
    {
        $this->attributes[$key] = $value;
        return $this;
    }

    /**
     * @param iterable<mixed, mixed> $attributes
     */
    public function setAttributes(iterable $attributes): SpanInterface
    {
        foreach ($attributes as $key => $value) {
            $this->attributes[\is_int($key) || \is_string($key) ? (string) $key : ''] = $value;
        }
        return $this;
    }

    /**
     * @param iterable<mixed, mixed> $attributes
     */
    public function addLink(SpanContextInterface $context, iterable $attributes = []): SpanInterface
    {
        return $this;
    }

    /**
     * @param iterable<mixed, mixed> $attributes
     */
    public function addEvent(string $name, iterable $attributes = [], ?int $timestamp = null): SpanInterface
    {
        return $this;
    }

    /**
     * @param iterable<mixed, mixed> $attributes
     */
    public function recordException(\Throwable $exception, iterable $attributes = []): SpanInterface
    {
        return $this;
    }

    public function updateName(string $name): SpanInterface
    {
        $this->name = $name;
        return $this;
    }

    public function setStatus(string $code, ?string $description = null): SpanInterface
    {
        $this->status = $code;
        $this->description = $description;
        return $this;
    }

    public function end(?int $endEpochNanos = null): void
    {
        $this->ended = true;
    }
}
